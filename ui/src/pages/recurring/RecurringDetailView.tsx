import { Pause, Play, Trash2 } from 'lucide-react'
import { Button } from '../../components/ui/Button'
import { Tabs } from '../../components/ui/Tabs'
import { JsonViewer } from '../../components/ui/JsonViewer'
import { relativeTime } from '../../lib/format'
import type { RecurringAction } from '../../types'
import { describeCron, statusLabel } from './recurringHelpers'
import shared from '../../styles/shared.module.css'
import styles from '../RecurringActions.module.css'

export function RecurringDetailView({ action, tab, onTabChange, onPauseResume, onDelete }: {
  action: RecurringAction
  tab: string
  onTabChange: (t: string) => void
  onPauseResume: () => void
  onDelete: () => void
}) {
  return (
    <div>
      <div className={styles.tabContainer}>
        <Tabs
          tabs={[
            { id: 'overview', label: 'Overview' },
            { id: 'template', label: 'Action Template' },
          ]}
          active={tab}
          onChange={onTabChange}
          size="sm"
        />
      </div>

      {tab === 'overview' && (
        <div className={styles.detailContent}>
          {Object.entries({
            'ID': action.id,
            'Namespace': action.namespace,
            'Tenant': action.tenant,
            'Status': statusLabel(action.enabled, action.next_execution_at),
            'Schedule': `${action.cron_expr} (${describeCron(action.cron_expr)})`,
            'Timezone': action.timezone,
            'Provider': action.provider,
            'Action Type': action.action_type,
            'Next Execution': action.next_execution_at ?? '-',
            'Last Executed': action.last_executed_at ? relativeTime(action.last_executed_at) : 'Never',
            'Execution Count': action.execution_count.toLocaleString(),
            'Max Executions': action.max_executions?.toLocaleString() ?? 'Unlimited',
            'Created': relativeTime(action.created_at),
            'Updated': relativeTime(action.updated_at),
            'End Date': action.ends_at ?? 'None',
            'Description': action.description ?? '-',
          }).map(([k, v]) => (
            <div key={k} className={shared.detailRow}>
              <span className={shared.detailLabel}>{k}</span>
              <span className={styles.detailValueWrap}>{v}</span>
            </div>
          ))}

          {action.labels && Object.keys(action.labels).length > 0 && (
            <div>
              <h3 className={styles.sectionTitle}>Labels</h3>
              {Object.entries(action.labels).map(([k, v]) => (
                <div key={k} className={shared.detailRow}>
                  <span className={shared.detailLabel}>{k}</span>
                  <span className={shared.detailValue}>{v}</span>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {tab === 'template' && (
        <div>
          <h3 className={styles.sectionTitle}>Payload</h3>
          <div className={styles.jsonViewerCard}>
            <JsonViewer data={action.payload} />
          </div>
          {action.metadata && Object.keys(action.metadata).length > 0 && (
            <div className={styles.subsection}>
              <h3 className={styles.sectionTitle}>Metadata</h3>
              <div className={styles.jsonViewerCard}>
                <JsonViewer data={action.metadata} />
              </div>
            </div>
          )}
          {action.dedup_key && (
            <div className={styles.subsection}>
              <h3 className={styles.sectionTitle}>Dedup Key Template</h3>
              <p className={shared.detailValue}>{action.dedup_key}</p>
            </div>
          )}
        </div>
      )}

      <div className={shared.actionButtons}>
        <Button
          variant={action.enabled ? 'secondary' : 'success'}
          size="sm"
          icon={action.enabled ? <Pause className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5" />}
          onClick={onPauseResume}
        >
          {action.enabled ? 'Pause' : 'Resume'}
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
