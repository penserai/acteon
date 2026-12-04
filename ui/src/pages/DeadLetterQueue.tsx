import { useEffect, useState } from 'react'
import { AlertTriangle } from 'lucide-react'
import { useDlqStats, useDlqEntries, useDlqEntry, useDlqRecovery } from '../api/hooks/useDlq'
import { useIdentity } from '../api/hooks/useIdentity'
import { PageHeader } from '../components/layout/PageHeader'
import { Badge } from '../components/ui/Badge'
import { Button } from '../components/ui/Button'
import { Input } from '../components/ui/Input'
import { Modal } from '../components/ui/Modal'
import { EmptyState } from '../components/ui/EmptyState'
import { Skeleton } from '../components/ui/Skeleton'
import { useToast } from '../components/ui/useToast'
import type { PermitReference } from '../types'
import styles from './DeadLetterQueue.module.css'

function parsePermits(text: string): PermitReference[] | undefined {
  if (!text.trim()) return undefined
  const value: unknown = JSON.parse(text)
  if (!Array.isArray(value) || value.some(item => typeof item !== 'object' || item === null || typeof item.id !== 'string' || !Number.isSafeInteger(item.accepted_revision) || item.accepted_revision < 1)) throw new Error('Permits must be an array of id and positive accepted_revision values')
  return value as PermitReference[]
}

function RecoveryDetail({ id, onClose }: { id: string; onClose: () => void }) {
  const detail = useDlqEntry(id)
  const mutation = useDlqRecovery(id)
  const { toast } = useToast()
  const [requestId, setRequestId] = useState<string>(() => crypto.randomUUID())
  const [claimToken, setClaimToken] = useState<string>()
  const [evidence, setEvidence] = useState('')
  const [permits, setPermits] = useState('')
  const [review, setReview] = useState<'replay' | 'acknowledge' | 'discard' | 'acknowledged' | 'discarded'>()
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [])
  const entry = detail.data
  const expired = !!entry?.claim_expires_at && entry.claim_expires_at * 1000 <= now
  const claimable = entry?.status === 'available' || (entry?.status === 'claimed' && expired)
  const terminal = entry?.status === 'acknowledged' || entry?.status === 'discarded'
  const resolve = review === 'acknowledged' || review === 'discarded'
  async function claim() {
    try {
      const result = await mutation.mutateAsync({ operation: 'claim', body: { request_id: requestId, lease_seconds: 60 } })
      if ('claim_token' in result) setClaimToken(result.claim_token)
      toast('success', 'Entry claimed')
    } catch (error) { toast('error', 'Claim not confirmed', (error as Error).message) }
  }
  async function confirm() {
    if (!review) return
    try {
      const operation = resolve ? 'resolve' : review as 'replay' | 'acknowledge' | 'discard'
      const body = resolve ? { attempt_id: entry?.attempt_id, resolution: review, evidence } : review === 'replay' ? { claim_token: claimToken } : review === 'acknowledge' ? { claim_token: claimToken, receipt: evidence } : { claim_token: claimToken, reason: evidence }
      await mutation.mutateAsync({ operation, body, permits: review === 'replay' ? parsePermits(permits) : undefined })
      toast('success', review === 'replay' ? 'Replay result recorded — inspect the outcome below' : 'Resolution recorded')
      setReview(undefined)
    } catch (error) { toast('error', 'Operation not confirmed — inspect the retained entry', (error as Error).message); setReview(undefined) }
  }
  return <Modal open onClose={onClose} title="Recover dead letter" size="xl">
    {detail.isLoading && <Skeleton className="h-40 w-full" />}
    {detail.error && <p role="alert">{detail.error.message}</p>}
    {entry && <div className={styles.detail}>
      <div><Badge>{entry.status}</Badge> <code>{entry.id}</code></div>
      <p>{entry.error}</p>
      <p>Original provider: {entry.provider}. Failed provider: {entry.failed_provider ?? entry.provider}. Attempts: {entry.attempts}.</p>
      {entry.claim_owner && <p>Claim owner: <code>{entry.claim_owner}</code></p>}
      {entry.attempt_id && <p>Attempt: <code>{entry.attempt_id}</code></p>}
      {entry.claim_expires_at && <p>Claim expires: {new Date(entry.claim_expires_at * 1000).toLocaleString()}</p>}
      {entry.payload_unavailable ? <p role="alert">Original payload cannot be decrypted. Replay is unavailable; inspect and resolve the failure explicitly.</p> : <details><summary>Original action</summary><pre>{JSON.stringify(entry.action, null, 2)}</pre></details>}
      {entry.receipt_unavailable && <p role="alert">The recorded result cannot be decrypted. Verify the provider outcome independently.</p>}
      {entry.replay_outcome && <div><h3>Recorded dispatch result</h3><p>A recorded result can contain a failed or rejected action. Check its body before acknowledging.</p><pre>{JSON.stringify(entry.replay_outcome, null, 2)}</pre></div>}
      {entry.resolution && <p>Resolution: {entry.resolution} · Resolved by: {entry.resolved_by}</p>}
      {entry.status === 'replaying' && <p role="alert">Replay started but its result is unknown. Do not resend. Check the provider and record reconciliation evidence below.</p>}
      {!terminal && <>
        {(claimable || (entry.status === 'claimed' && !claimToken && !expired)) && <div className={styles.detail}>
          <Input label="Claim request UUID" value={requestId} onChange={e => setRequestId(e.target.value)} />
          <p>Keep this UUID to recover a lost claim response. After expiry, create a new UUID. Claim tokens remain in this dialog only.</p>
          <div className={styles.actions}><Button disabled={mutation.isPending} onClick={() => void claim()}>Claim or recover claim</Button><Button variant="secondary" disabled={mutation.isPending} onClick={() => setRequestId(crypto.randomUUID())}>New claim UUID</Button></div>
        </div>}
        {claimToken && entry.status === 'claimed' && !expired && !entry.payload_unavailable && <>
          <Input label="Current permit references (JSON, if required)" value={permits} onChange={e => setPermits(e.target.value)} placeholder='[{"id":"permit-id","accepted_revision":1}]' />
          <Button disabled={mutation.isPending} onClick={() => setReview('replay')}>Review replay</Button>
        </>}
        <Input label="Resolution evidence or discard reason" value={evidence} maxLength={4096} onChange={e => setEvidence(e.target.value)} />
        <div className={styles.actions}>
          {claimToken && <><Button variant="secondary" disabled={mutation.isPending || !evidence.trim()} onClick={() => setReview('acknowledge')}>Review acknowledgment</Button><Button variant="danger" disabled={mutation.isPending || !evidence.trim()} onClick={() => setReview('discard')}>Review discard</Button></>}
          {(entry.status === 'replaying' || entry.status === 'replayed') && <><Button variant="secondary" disabled={mutation.isPending || !evidence.trim()} onClick={() => setReview('acknowledged')}>Reconcile as acknowledged</Button><Button variant="danger" disabled={mutation.isPending || !evidence.trim()} onClick={() => setReview('discarded')}>Reconcile as discarded</Button></>}
        </div>
      </>}
      {review && <section className={styles.review} aria-label="Review recovery operation">
        <h3>Confirm {review}</h3>
        <p>{review === 'replay' ? 'The retained original action will pass through current dispatch checks, rules, templates and provider execution. This may cause an external effect.' : 'This records your resolution evidence. The original entry and any replay receipt remain available during retention.'}</p>
        {review !== 'replay' && <blockquote>{evidence}</blockquote>}
        <div className={styles.actions}><Button variant="secondary" disabled={mutation.isPending} onClick={() => setReview(undefined)}>Cancel review</Button><Button loading={mutation.isPending} onClick={() => void confirm()}>Confirm operation</Button></div>
      </section>}
    </div>}
  </Modal>
}

export function DeadLetterQueue() {
  const identity = useIdentity()
  const stats = useDlqStats()
  const [cursor, setCursor] = useState<string>()
  const [includeResolved, setIncludeResolved] = useState(false)
  const [selected, setSelected] = useState<string>()
  const entries = useDlqEntries(cursor, includeResolved, !!stats.data?.recoverable)
  const canManage = identity.data?.role === 'operator' || identity.data?.role === 'admin'
  return <div>
    <PageHeader title="Dead-Letter Queue" />
    {(stats.isLoading || identity.isLoading) && <Skeleton className="h-40 w-full" />}
    {(stats.error || identity.error) && <p role="alert">{(stats.error ?? identity.error)?.message}</p>}
    {stats.data && <div className={styles.statsCard}><Badge variant={stats.data.enabled ? 'success' : 'neutral'}>{stats.data.enabled ? 'Enabled' : 'Disabled'}</Badge><span>Unresolved entries: <strong>{stats.data.count}{stats.data.count_is_exact ? '' : '+'}</strong></span>{!stats.data.count_is_exact && <span>Lower bound; browse all pages.</span>}</div>}
    {stats.data && !stats.data.enabled && <EmptyState icon={<AlertTriangle />} title="DLQ disabled" description="Enable executor.dlq_enabled in your server configuration." />}
    {stats.data?.enabled && !stats.data.recoverable && <p role="alert">This server or custom sink does not support recovery. Destructive draining is unavailable.</p>}
    {stats.data?.recoverable && <>
      <div className={styles.actions}><label><input type="checkbox" checked={includeResolved} onChange={e => { setIncludeResolved(e.target.checked); setCursor(undefined) }} /> Include resolved entries</label><Button size="sm" variant="secondary" onClick={() => void entries.refetch()}>Refresh entries</Button></div>
      {entries.error && <p role="alert">{entries.error.message}</p>}
      {entries.isLoading && <Skeleton className="h-40 w-full" />}
      {entries.data?.entries.length === 0 && <p className={styles.infoText}>{entries.data.next_cursor ? 'No matching entries on this page. Continue to the next page.' : 'No matching entries on this page.'}</p>}
      <div className={styles.entries}>{entries.data?.entries.map(entry => <article className={styles.entry} key={entry.id}>
        <div><Badge>{entry.status}</Badge> <strong>{entry.provider} / {entry.action_type}</strong></div><p>{entry.error}</p><p>{new Date(entry.timestamp * 1000).toLocaleString()} · {entry.attempts} attempt(s)</p><code>{entry.id}</code>
        {canManage && <Button size="sm" variant="secondary" onClick={() => setSelected(entry.id)}>Inspect and recover</Button>}
      </article>)}</div>
      <div className={styles.actions}><Button variant="secondary" disabled={!cursor || entries.isFetching} onClick={() => setCursor(undefined)}>First page</Button><Button variant="secondary" disabled={!entries.data?.next_cursor || entries.isFetching} onClick={() => setCursor(entries.data?.next_cursor ?? undefined)}>Next page</Button></div>
    </>}
    {selected && canManage && <RecoveryDetail key={`${identity.data?.credential_id}:${selected}`} id={selected} onClose={() => setSelected(undefined)} />}
  </div>
}
