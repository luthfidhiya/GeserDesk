import { describe, expect, it } from 'vitest'
import { localizeError } from '@/lib/errors'

describe('localizeError', () => {
  it('puts a known message into the language, keeping what is around it', () => {
    expect(localizeError('Sudah berjalan. Hentikan dulu.', 'en')).toBe('Already running. Stop it first.')
    expect(localizeError('ctrl+banana: unknown key "banana"', 'id')).toBe('ctrl+banana: tombol "banana" tidak dikenal')
    expect(localizeError('layar a dan b saling tumpang tindih', 'en')).toBe('screens a and b overlap')
  })

  it('says why the server does not share its screen', () => {
    expect(localizeError('the server has no virtual display driver', 'id')).toContain('driver monitor virtual belum terpasang')
    expect(localizeError('connect this computer to the server first', 'en')).toBe('connect this computer to the server as a client first')
  })

  it('says what was answered at the server', () => {
    expect(localizeError('the person at the server said no', 'id')).toBe('permintaan ditolak di server')
    expect(localizeError('nobody answered at the server', 'id')).toBe('tidak ada yang menjawab di server')
    expect(localizeError('stopped from the server', 'id')).toBe('dihentikan dari server')
    expect(localizeError('lenovo1 tidak sedang meminta atau menampilkan layar ini', 'en')).toBe('lenovo1 neither asks for this screen nor shows it')
  })

  it('leaves a message it does not know as it is', () => {
    expect(localizeError('something odd happened', 'id')).toBe('something odd happened')
    expect(localizeError('Sudah berjalan. Hentikan dulu.', 'id')).toBe('Sudah berjalan. Hentikan dulu.')
  })
})
