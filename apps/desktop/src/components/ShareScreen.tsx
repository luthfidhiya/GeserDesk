import { useT } from '@/lib/i18n'
import type { Choice, Quality, Share } from '@/types'

const SELECT = 'h-7 rounded-md border bg-background px-2 text-xs text-foreground'

/** How good the pictures of every wireless monitor are. */
export function QualityRow({ quality, onChange }: { quality: Quality; onChange: (quality: Quality) => void }) {
  const t = useT()
  const options: Record<Quality, [label: string, about: string]> = {
    saver: [t('Hemat', 'Saver'), t('30 fps, ringan untuk Wi-Fi dan baterai', '30 fps, easy on Wi-Fi and the battery')],
    balanced: [t('Seimbang', 'Balanced'), t('30 fps, untuk kerja biasa', '30 fps, for ordinary work')],
    max: [t('Maksimal', 'Best'), t('60 fps, paling mulus dan tajam, perlu Wi-Fi yang kuat', '60 fps, smoothest and sharpest, needs good Wi-Fi')],
  }
  return (
    <div className="flex items-center gap-2 text-xs text-muted-foreground">
      <span>{t('Kualitas gambar:', 'Picture quality:')}</span>
      <select
        className={SELECT}
        aria-label={t('Kualitas gambar monitor nirkabel', 'Picture quality of the wireless monitor')}
        value={quality}
        onChange={(e) => onChange(e.target.value as Quality)}
      >
        {(Object.keys(options) as Quality[]).map((q) => (
          <option key={q} value={q}>
            {options[q][0]}
          </option>
        ))}
      </select>
      <span>{options[quality][1]}</span>
    </div>
  )
}

/** What a client gets when it asks to be a wireless monitor, and whether it is one right now. */
export function ShareScreenRow({
  name,
  share,
  watching,
  onChange,
}: {
  name: string
  share: Share
  watching: Choice | null
  onChange: (share: Share) => void
}) {
  const t = useT()
  const options: [Share, string][] = [
    ['ask', t('Tanya dulu', 'Ask first')],
    ['extend', t('Perluas', 'Extend')],
    ['mirror', t('Cermin', 'Mirror')],
    ['never', t('Selalu tolak', 'Always refuse')],
  ]
  return (
    <div className="flex items-center gap-2 text-xs text-muted-foreground">
      <span>{t('Saat minta jadi monitor nirkabel:', 'When it asks to be a wireless monitor:')}</span>
      <select
        className={SELECT}
        aria-label={t(`Kalau ${name} minta jadi monitor nirkabel`, `When ${name} asks to be a wireless monitor`)}
        value={share}
        onChange={(e) => onChange(e.target.value as Share)}
      >
        {options.map(([value, label]) => (
          <option key={value} value={value}>
            {label}
          </option>
        ))}
      </select>
      {watching && (
        <span className="ml-auto font-medium" style={{ color: 'var(--warn)' }}>
          {watching.mode === 'extend' ? t('Jadi monitor tambahan', 'Is an extra monitor') : t('Mencerminkan layar ini', 'Mirrors this screen')}
        </span>
      )}
    </div>
  )
}
