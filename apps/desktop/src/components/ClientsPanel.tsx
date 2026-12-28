import { useEffect, useState } from 'react'
import { DriverHint } from '@/components/DriverPanel'
import { Panel } from '@/components/Panel'
import { PendingApprovals } from '@/components/PendingApprovals'
import { RevokeButton } from '@/components/ScreenList'
import { ScreenSwitch } from '@/components/ScreenSwitch'
import { QualityRow, ShareScreenRow } from '@/components/ShareScreen'
import { Badge } from '@/components/ui/badge'
import { errorText, ipc } from '@/lib/ipc'
import type { DeskSnapshot, Pending, Quality, Share, TrustedClient } from '@/types'
import { useT } from '@/lib/i18n'

const POLL_MS = 2000

interface Props {
  /** The running server's desk, to mark who is connected; none when no server runs. */
  desk: DeskSnapshot | null
  refresh: () => Promise<void>
  /** Answers to the requests waiting at the top, where they can be found again after the panel for them was closed. */
  onTrust: (p: Pending) => void
  onDismiss: (p: Pending) => void
  problem: string | null
  onClose: () => void
}

/**
 * The computers waiting to be trusted, then the ones this server trusts, read from its
 * config file, so the list works with no server running. While one runs, the ones connected now are marked, and a computer
 * connected without being trusted (TLS off) is listed too.
 */
export function ClientsPanel({ desk, refresh, onTrust, onDismiss, problem: answering, onClose }: Props) {
  const t = useT()
  const [trusted, setTrusted] = useState<TrustedClient[] | null>(null)
  const [problem, setProblem] = useState<string | null>(null)

  const load = () =>
    ipc.trustedClients().then(
      (list) => {
        setTrusted(list)
        setProblem(null)
      },
      (e) => setProblem(errorText(e)),
    )

  useEffect(() => {
    void load()
    const id = window.setInterval(() => void load(), POLL_MS)
    return () => window.clearInterval(id)
  }, [])

  const revoke = async (name: string) => {
    try {
      await ipc.revokeClient(name)
      await Promise.all([load(), refresh()])
    } catch (e) {
      setProblem(`${t('Gagal', 'Failed')}: ${errorText(e)}`)
    }
  }

  const setOff = async (name: string, disabled: boolean) => {
    try {
      await ipc.setScreenDisabled(name, disabled)
      await Promise.all([load(), refresh()])
    } catch (e) {
      setProblem(`${t('Gagal', 'Failed')}: ${errorText(e)}`)
    }
  }

  const setShare = async (name: string, share: Share) => {
    try {
      await ipc.setShare(name, share)
      await Promise.all([load(), refresh()])
    } catch (e) {
      setProblem(`${t('Gagal', 'Failed')}: ${errorText(e)}`)
    }
  }

  const setQuality = async (quality: Quality) => {
    try {
      await ipc.setQuality(quality)
      await refresh()
    } catch (e) {
      setProblem(`${t('Gagal', 'Failed')}: ${errorText(e)}`)
    }
  }

  const connected = new Set((desk?.screens ?? []).filter((s) => !s.local && s.connected).map((s) => s.name))
  const names = [...new Set([...(trusted ?? []).map((c) => c.name), ...connected])]
  // Off by the running server's word when there is one, else by the config file's.
  const isOff = (name: string) =>
    desk?.screens.find((s) => s.name === name)?.disabled ?? trusted?.find((c) => c.name === name)?.disabled ?? false
  const shareOf = (name: string): Share =>
    desk?.screens.find((s) => s.name === name)?.share ?? trusted?.find((c) => c.name === name)?.share ?? 'ask'
  const monitors = (name: string) => desk?.screens.find((s) => s.name === name)?.monitors ?? []
  const fingerprint = (name: string) => trusted?.find((c) => c.name === name)?.fingerprint
  // Connected ones first, then by name.
  names.sort((a, b) => Number(connected.has(b)) - Number(connected.has(a)) || a.localeCompare(b))

  return (
    <Panel title={t('Daftar client', 'Clients')} onClose={onClose}>
      {desk && desk.pending.length > 0 && (
        <section className="space-y-1">
          <h2 className="text-sm font-semibold">{t('Menunggu persetujuan', 'Waiting for approval')}</h2>
          <PendingApprovals pending={desk.pending} onTrust={onTrust} onDismiss={onDismiss} />
          {answering && (
            <p className="text-sm" style={{ color: 'var(--bad)' }}>
              {answering}
            </p>
          )}
        </section>
      )}
      {trusted && names.length === 0 && (
        <p className="text-sm text-muted-foreground">{t('Belum ada client yang dipercaya.', 'No trusted clients yet.')}</p>
      )}
      <div className="divide-y">
        {names.map((name) => {
          const fp = fingerprint(name)
          const sizes = monitors(name).map((m) => `${m.w}×${m.h}`).join(', ')
          return (
            <div key={name} className="space-y-1 py-3 first:pt-0">
              <div className="flex items-center gap-2 font-semibold">
                {name}
                {fp && (
                  <Badge variant="outline" title={fp} style={{ color: 'var(--ok)' }}>
                    {t('terpercaya', 'trusted')}
                  </Badge>
                )}
                <span className="ml-auto">
                  <ScreenSwitch
                    name={name}
                    connected={connected.has(name)}
                    disabled={isOff(name)}
                    onToggle={(d) => void setOff(name, d)}
                  />
                </span>
                {fp && <RevokeButton onConfirm={() => void revoke(name)} />}
              </div>
              <p className="text-xs text-muted-foreground">
                {isOff(name)
                  ? t('Nonaktif', 'Off')
                  : connected.has(name)
                    ? t(`Terhubung · ${monitors(name).length} monitor: ${sizes}`, `Connected · ${monitors(name).length} monitor(s): ${sizes}`)
                    : t('Tidak terhubung', 'Not connected')}
              </p>
              {/* Without a certificate there is nobody to allow: the server refuses it then. */}
              {fp && desk?.tls !== false && desk?.extra_monitor !== 'unsupported' && (
                <ShareScreenRow
                  name={name}
                  share={shareOf(name)}
                  watching={desk?.screens.find((s) => s.name === name)?.watching ?? null}
                  onChange={(share) => void setShare(name, share)}
                />
              )}
            </div>
          )
        })}
      </div>
      {desk?.tls && desk.extra_monitor !== 'unsupported' && names.length > 0 && (
        <div className="space-y-2 border-t pt-3">
          <p className="text-sm font-semibold">{t('Monitor nirkabel', 'Wireless monitor')}</p>
          <QualityRow quality={desk.quality} onChange={(q) => void setQuality(q)} />
        </div>
      )}
      {names.some((n) => shareOf(n) === 'extend') && <DriverHint />}
      {problem && (
        <p className="text-sm" style={{ color: 'var(--bad)' }}>
          {problem}
        </p>
      )}
    </Panel>
  )
}
