import { Pencil, Trash2 } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Tabs } from '../../components/ui/Tabs'
import { relativeTime, formatDurationSeconds } from '../../lib/format'
import type { RetentionPolicy } from '../../types'
import shared from '../../styles/shared.module.css'
import styles from '../RetentionPolicies.module.css'

export function RetentionDetailView({ policy, tab, onTabChange, onEdit, onDelete }: {
  policy: RetentionPolicy
  tab: string
  onTabChange: (t: string) => void
  onEdit: () => void
  onDelete: () => void
}) {
  return (
    <div>
      <div className={styles.tabContainer}>
        <Tabs
          tabs={[
            { id: 'overview', label: 'Overview' },
          ]}
          active={tab}
          onChange={onTabChange}
          size="sm"
        />
      </div>

      {tab === 'overview' && (
        <div className={styles.detailContent}>
          {Object.entries({
            'ID': policy.id,
            'Namespace': policy.namespace,
            'Tenant': policy.tenant,
            'Audit TTL': formatDurationSeconds(policy.audit_ttl_seconds),
            'State TTL': formatDurationSeconds(policy.state_ttl_seconds),
            'Event TTL': formatDurationSeconds(policy.event_ttl_seconds),
            'Timeline events TTL': formatDurationSeconds(policy.timeline_ttl_seconds ?? 604800),
            'Local CDC ledger TTL': formatDurationSeconds(policy.cdc_ledger_ttl_seconds ?? 86400),
            'CDC archive TTL': formatDurationSeconds(policy.cdc_archive_ttl_seconds ?? 2592000),
            'Compliance Hold': policy.compliance_hold ? 'Enabled' : 'Disabled',
            'Status': policy.enabled ? 'Enabled' : 'Disabled',
            'Description': policy.description ?? '-',
            'Created': relativeTime(policy.created_at),
            'Updated': relativeTime(policy.updated_at),
          }).map(([k, v]) => (
            <div key={k} className={shared.detailRow}>
              <span className={shared.detailLabel}>{k}</span>
              <span className={styles.detailValueWrap}>{v}</span>
            </div>
          ))}

          {policy.labels && Object.keys(policy.labels).length > 0 && (
            <div>
              <h3 className={styles.sectionTitle}>Labels</h3>
              {Object.entries(policy.labels).map(([k, v]) => (
                <div key={k} className={shared.detailRow}>
                  <span className={shared.detailLabel}>{k}</span>
                  <span className={shared.detailValue}>{v}</span>
                </div>
              ))}
            </div>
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
