import { useEffect, useMemo, useRef, useState } from 'react'
import { useSearchParams } from 'react-router-dom'
import { ShieldCheck } from 'lucide-react'
import { Badge } from '../../components/ui/Badge'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { Select } from '../../components/ui/Select'
import { EmptyState } from '../../components/ui/EmptyState'
import { useToast } from '../../components/ui/useToast'
import { relativeTime, formatCountdown } from '../../lib/format'
import {
  useBusApprovals,
  useApproveBusApproval,
  useRejectBusApproval,
  type BusApprovalStatus,
  type BusApprovalView,
} from '../../api/hooks/useBus'
import shared from '../../styles/shared.module.css'
import styles from '../Bus.module.css'

export function ApprovalsPanel() {
  const [searchParams, setSearchParams] = useSearchParams()
  const focusId = searchParams.get('approval_id') ?? ''
  // Default the status filter to "all" when deep-linked so the
  // target row is visible regardless of its current state — a
  // conversation thread frequently links to an already-approved
  // record for audit, not a still-pending one.
  const [statusFilter, setStatusFilter] = useState<BusApprovalStatus | ''>(
    focusId ? '' : 'pending',
  )
  const { data, isLoading } = useBusApprovals({
    status: statusFilter || undefined,
  })
  const approve = useApproveBusApproval()
  const reject = useRejectBusApproval()
  const { toast } = useToast()

  const approvals = data?.approvals ?? []

  return (
    <div>
      <div className="mb-4">
        <Select
          options={[
            { value: 'pending', label: 'Pending' },
            { value: 'approving', label: 'Approving (incomplete or blocked)' },
            { value: 'approved', label: 'Approved' },
            { value: 'rejected', label: 'Rejected' },
            { value: 'expired', label: 'Expired' },
            { value: '', label: 'All' },
          ]}
          value={statusFilter}
          onChange={(e) => setStatusFilter(e.target.value as BusApprovalStatus | '')}
        />
      </div>
      {isLoading ? (
        <div className={styles.timestampCell}>Loading approvals…</div>
      ) : approvals.length === 0 ? (
        <EmptyState
          icon={<ShieldCheck className="h-12 w-12" />}
          title={statusFilter ? `No ${statusFilter} approvals` : 'No approvals'}
          description="Bus approvals are created when a tool-call POST sets require_approval=true."
        />
      ) : (
        <div className={styles.approvalsList}>
          {approvals.map((a) => (
            <BusApprovalCard
              key={a.approval_id}
              approval={a}
              focused={a.approval_id === focusId}
              onFocusConsumed={() => {
                // Clear the deep-link param after the card has
                // mounted + scrolled. Operators can refresh without
                // re-pulsing the same row, and the URL stays clean
                // for sharing.
                const next = new URLSearchParams(searchParams)
                next.delete('approval_id')
                setSearchParams(next, { replace: true })
              }}
              onApprove={(decided_by, decision_note) =>
                approve.mutate(
                  { id: a.approval_id, decision: { decided_by, decision_note } },
                  {
                    onSuccess: (result) => {
                      if (result.approval.status === 'approved') {
                        toast('success', 'Approved')
                      } else {
                        setStatusFilter('approving')
                        toast('warning', 'Published; finalization uncertain', 'The receipt is available. Recovery will reconcile the approval.')
                      }
                    },
                    onError: (err) => {
                      setStatusFilter('')
                      toast('error', 'Approve failed', (err as Error).message)
                    },
                  },
                )
              }
              onReject={(decided_by, decision_note) =>
                reject.mutate(
                  { id: a.approval_id, decision: { decided_by, decision_note } },
                  {
                    onSuccess: () => toast('success', 'Rejected'),
                    onError: (err) => toast('error', 'Reject failed', (err as Error).message),
                  },
                )
              }
            />
          ))}
        </div>
      )}
    </div>
  )
}

function BusApprovalCard({
  approval,
  focused,
  onFocusConsumed,
  onApprove,
  onReject,
}: {
  approval: BusApprovalView
  focused?: boolean
  onFocusConsumed?: () => void
  onApprove: (decided_by: string, decision_note?: string) => void
  onReject: (decided_by: string, decision_note?: string) => void
}) {
  const [decidedBy, setDecidedBy] = useState('')
  const [note, setNote] = useState('')
  const [countdown, setCountdown] = useState(formatCountdown(approval.expires_at))
  const cardRef = useRef<HTMLElement>(null)
  useEffect(() => {
    const t = setInterval(() => setCountdown(formatCountdown(approval.expires_at)), 1000)
    return () => clearInterval(t)
  }, [approval.expires_at])
  // Scroll the deep-linked card into view on mount and let the
  // parent clear the URL param so the highlight only fires once.
  useEffect(() => {
    if (focused && cardRef.current) {
      cardRef.current.scrollIntoView({ behavior: 'smooth', block: 'center' })
      onFocusConsumed?.()
    }
  }, [focused, onFocusConsumed])
  const envelopeStr = useMemo(() => JSON.stringify(approval.envelope, null, 2), [approval.envelope])
  // Pending and Approving both expose decision controls — Pending
  // is the first decision; Approving is the manual retry path
  // (the produce failed mid-flight; calling approve again retries
  // it without overwriting the original decided_by).
  const decidable = approval.status === 'pending' || approval.status === 'approving'
  const isRetrying = approval.status === 'approving'

  return (
    <article
      ref={cardRef}
      aria-label={`Approval ${approval.approval_id.slice(0, 8)}`}
      className={`${styles.approvalCard} ${focused ? styles.approvalCardHighlighted : ''}`}
    >
      <div className={styles.cardHeader}>
        <Badge
          variant={
            approval.status === 'pending'
              ? 'warning'
              : approval.status === 'approving'
                // Approving = operator decided, produce mid-flight.
                // Surfaced as `info` so it visually distinguishes
                // from still-pending (warning, decision-needed) and
                // from approved (success, fully done).
                ? 'info'
                : approval.status === 'approved'
                  ? 'success'
                  : 'neutral'
          }
        >
          {approval.status}
        </Badge>
        <span className={styles.timestamp}>{relativeTime(approval.created_at)}</span>
      </div>
      <div className={styles.detailsContainer}>
        <p>
          <span className={shared.detailLabel}>ID:</span>{' '}
          <span className={styles.idCell}>{approval.approval_id}</span>
        </p>
        <p>
          <span className={shared.detailLabel}>Conversation:</span>{' '}
          <span className={styles.idCell}>{approval.conversation_id}</span>
        </p>
        <p>
          <span className={shared.detailLabel}>Envelope:</span> {approval.envelope_kind}{' '}
          ({approval.correlation_token})
        </p>
        {approval.reason && (
          <p>
            <span className={shared.detailLabel}>Reason:</span> {approval.reason}
          </p>
        )}
        {approval.decided_by && (
          <p>
            <span className={shared.detailLabel}>Decided by:</span> {approval.decided_by}
            {approval.decision_note && ` — ${approval.decision_note}`}
          </p>
        )}
        {approval.produced_offset !== null && approval.produced_offset !== undefined && (
          <p>
            <span className={shared.detailLabel}>Produced:</span> partition{' '}
            {approval.produced_partition}, offset {approval.produced_offset}
          </p>
        )}
      </div>
      <details>
        <summary className="cursor-pointer text-xs text-gray-500 mb-2">Show envelope payload</summary>
        <pre className={styles.envelopePreview}>{envelopeStr}</pre>
      </details>
      <div className={styles.metadataRow}>
        <span>Expires: {countdown}</span>
      </div>
      {decidable && (
        <>
          {isRetrying && (
            <p className="text-xs mb-2" style={{ color: 'var(--text-warning, #d97706)' }}>
              {approval.delivery_error
                ? `Delivery blocked: ${approval.delivery_error}. Repair the configuration, then click Retry produce to retry. Automatic retries are paused.`
                : 'Delivery is incomplete or its receipt is uncertain. Click Retry produce to retry. Consumers must deduplicate by call_id because an earlier attempt may have published.'}
              {' '}The original decision identity is preserved.
            </p>
          )}
          <div className={styles.decisionForm}>
            <Input
              placeholder={
                isRetrying
                  ? `decided_by (locked: ${approval.decided_by})`
                  : 'decided_by (operator id)'
              }
              value={isRetrying ? approval.decided_by ?? '' : decidedBy}
              onChange={(e) => setDecidedBy(e.target.value)}
              disabled={isRetrying}
            />
            <Input
              placeholder="decision_note (optional)"
              value={note}
              onChange={(e) => setNote(e.target.value)}
            />
          </div>
          <div className={styles.actionButtons}>
            {/* Reject is only valid from Pending — Approving means
                the operator already approved and the produce is
                in flight. The server returns 409 if asked to
                reject from Approving; hide the button to match. */}
            {!isRetrying && (
              <Button
                variant="danger"
                size="md"
                disabled={!decidedBy}
                onClick={() => onReject(decidedBy, note || undefined)}
              >
                Reject
              </Button>
            )}
            <Button
              variant="success"
              size="md"
              disabled={isRetrying ? false : !decidedBy}
              onClick={() =>
                onApprove(
                  isRetrying ? approval.decided_by ?? '' : decidedBy,
                  note || undefined,
                )
              }
            >
              {isRetrying ? 'Retry produce' : 'Approve'}
            </Button>
          </div>
        </>
      )}
    </article>
  )
}
