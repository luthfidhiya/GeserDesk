import { useT } from '@/lib/i18n'
import type { Choice, Share } from '@/types'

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
        className="h-7 rounded-md border bg-background px-2 text-foreground"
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
