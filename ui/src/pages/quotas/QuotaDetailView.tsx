import { Pencil, Trash2 } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Tabs } from '../../components/ui/Tabs'
import { relativeTime } from '../../lib/format'
import type { QuotaPolicy, QuotaUsage } from '../../types'
import { windowLabel, behaviorLabel } from './quotaHelpers'
import shared from '../../styles/shared.module.css'
import styles from '../Quotas.module.css'

export function QuotaDetailView({ quota, usage, tab, onTabChange, onEdit, onDelete }: {
  quota: QuotaPolicy
  usage: QuotaUsage | null
  tab: string
  onTabChange: (t: string) => void
  onEdit: () => void
  onDelete: () => void
}) {
  const usedPct = usage && usage.limit > 0
    ? Math.min((usage.used / usage.limit) * 100, 100)
    : 0
  const pctColorClass = usedPct > 90
    ? styles.progressRed
    : usedPct > 75
      ? styles.progressYellow
      : styles.progressGreen

  return (
    <div>
      <div className={styles.tabContainer}>
        <Tabs
          tabs={[
            { id: 'overview', label: 'Overview' },
            { id: 'usage', label: 'Usage' },
          ]}
          active={tab}
          onChange={onTabChange}
          size="sm"
        />
      </div>

      {tab === 'overview' && (
        <div className={styles.detailContent}>
          {Object.entries({
            'ID': quota.id,
            'Namespace': quota.namespace,
            'Tenant': quota.tenant,
            'Principal': quota.principal ?? (quota.per_principal ? '* (per caller)' : '* (any caller)'),
            'Max Actions': quota.max_actions.toLocaleString(),
            'Window': windowLabel(quota.window),
            'Overage Behavior': behaviorLabel(quota.overage_behavior),
            'Status': quota.enabled ? 'Enabled' : 'Disabled',
            'Description': quota.description ?? '-',
            'Created': relativeTime(quota.created_at),
            'Updated': relativeTime(quota.updated_at),
          }).map(([k, v]) => (
            <div key={k} className={shared.detailRow}>
              <span className={shared.detailLabel}>{k}</span>
              <span className={styles.detailValueWrap}>{v}</span>
            </div>
          ))}

          {quota.labels && Object.keys(quota.labels).length > 0 && (
            <div>
              <h3 className={styles.sectionTitle}>Labels</h3>
              {Object.entries(quota.labels).map(([k, v]) => (
                <div key={k} className={shared.detailRow}>
                  <span className={shared.detailLabel}>{k}</span>
                  <span className={shared.detailValue}>{v}</span>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {tab === 'usage' && (
        <div>
          {usage ? (
            <div className={styles.usageSection}>
              <h3 className={styles.usageSectionTitle}>
                Current {windowLabel(usage.window)} Usage
              </h3>
              <div className={styles.usageBarLarge}>
                <div
                  className={`${styles.usageBarFill} ${pctColorClass}`}
                  style={{ width: `${usedPct}%` }}
                />
              </div>
              <div className={styles.usageStats}>
                <span>{usage.used.toLocaleString()} used</span>
                <span>{usage.remaining.toLocaleString()} remaining</span>
                <span>{usage.limit.toLocaleString()} limit</span>
              </div>
              <div className={`${styles.detailContent} ${styles.usageDetailSpacing}`}>
                <div className={shared.detailRow}>
                  <span className={shared.detailLabel}>Resets At</span>
                  <span className={styles.detailValueWrap}>{relativeTime(usage.resets_at)}</span>
                </div>
                <div className={shared.detailRow}>
                  <span className={shared.detailLabel}>Utilization</span>
                  <span className={styles.detailValueWrap}>{usedPct.toFixed(1)}%</span>
                </div>
              </div>
            </div>
          ) : (
            <p className={shared.detailLabel}>No usage data available.</p>
          )}
        </div>
      )}

      <div className={shared.actionButtons}>
        <Button
          variant="secondary"
          size="sm"
          icon={<Pencil className="h-3.5 w-3.5" />}
          onClick={onEdit}
        >
          Edit
        </Button>
        <Button
          variant="danger"
          size="sm"
          icon={<Trash2 className="h-3.5 w-3.5" />}
          onClick={onDelete}
        >
          Delete
        </Button>
      </div>
    </div>
  )
}
