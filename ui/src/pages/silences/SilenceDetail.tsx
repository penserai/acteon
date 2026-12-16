import { useState } from 'react'
import { Badge } from '../../components/ui/Badge'
import { Button } from '../../components/ui/Button'
import { Input } from '../../components/ui/Input'
import { formatCountdown, relativeTime } from '../../lib/format'
import type { Silence } from '../../types'
import { MatchersSummary } from './MatchersSummary'
import shared from '../../styles/shared.module.css'
import styles from '../Silences.module.css'

export function SilenceDetail({
  silence,
  onExtend,
  extending,
}: {
  silence: Silence
  onExtend: (minutesFromNow: number) => void
  extending: boolean
}) {
  const [extendMinutes, setExtendMinutes] = useState('60')

  return (
    <div className={styles.detailContent}>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Status</span>
        <Badge variant={silence.active ? 'success' : 'neutral'}>
          {silence.active ? 'Active' : 'Expired'}
        </Badge>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>ID</span>
        <span className={styles.detailValueWrap}>{silence.id}</span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Tenant</span>
        <span className={styles.detailValueWrap}>{silence.tenant}</span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Namespace</span>
        <span className={styles.detailValueWrap}>{silence.namespace}</span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Created by</span>
        <span className={styles.detailValueWrap}>{silence.created_by}</span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Comment</span>
        <span className={styles.detailValueWrap}>{silence.comment || '—'}</span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Starts</span>
        <span className={styles.detailValueWrap}>{relativeTime(silence.starts_at)}</span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Ends</span>
        <span className={styles.detailValueWrap}>
          {silence.active ? formatCountdown(silence.ends_at) : relativeTime(silence.ends_at)}
        </span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Created</span>
        <span className={styles.detailValueWrap}>{relativeTime(silence.created_at)}</span>
      </div>
      <div className={shared.detailRow}>
        <span className={shared.detailLabel}>Updated</span>
        <span className={styles.detailValueWrap}>{relativeTime(silence.updated_at)}</span>
      </div>

      <h3 className={styles.sectionTitle}>Matchers (AND)</h3>
      <MatchersSummary matchers={silence.matchers} />

      {silence.active && (
        <>
          <h3 className={styles.sectionTitle}>Extend silence</h3>
          <div className={styles.matcherRow}>
            <div className={styles.matcherRowInput}>
              <Input
                type="number"
                min="1"
                value={extendMinutes}
                onChange={(e) => setExtendMinutes(e.target.value)}
                placeholder="Additional minutes"
              />
            </div>
            <Button
              size="sm"
              loading={extending}
              onClick={() => {
                const m = parseInt(extendMinutes, 10)
                if (Number.isFinite(m) && m > 0) onExtend(m)
              }}
            >
              Extend
            </Button>
          </div>
        </>
      )}
    </div>
  )
}
