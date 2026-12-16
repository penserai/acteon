import { Link } from 'react-router-dom'
import type { BusAgent } from '../../api/hooks/useBus'
import { Badge } from '../../components/ui/Badge'
import { EmptyState } from '../../components/ui/EmptyState'
import { absoluteTime, relativeTime } from '../../lib/format'
import { adminVariant } from './agentVariants'
import styles from '../Agents.module.css'

export function OverviewPanel({ agent }: { agent: BusAgent }) {
  return (
    <div className={styles.section}>
      <h3 className={styles.sectionTitle}>Identity</h3>
      <dl className={styles.metaGrid}>
        <dt className={styles.metaLabel}>agent_id</dt><dd className={styles.metaValue}>{agent.agent_id}</dd>
        <dt className={styles.metaLabel}>namespace / tenant</dt><dd className={styles.metaValue}>{agent.namespace} / {agent.tenant}</dd>
        <dt className={styles.metaLabel}>inbox topic</dt><dd className={styles.metaValue}>{agent.inbox_topic}</dd>
        <dt className={styles.metaLabel}>heartbeat TTL</dt><dd className={styles.metaValue}>{agent.heartbeat_ttl_ms} ms</dd>
        <dt className={styles.metaLabel}>last heartbeat</dt>
        <dd className={styles.metaValue}>
          {agent.last_heartbeat_at ? `${absoluteTime(agent.last_heartbeat_at)} (${relativeTime(agent.last_heartbeat_at)})` : 'never'}
        </dd>
        <dt className={styles.metaLabel}>created</dt><dd className={styles.metaValue}>{absoluteTime(agent.created_at)}</dd>
        <dt className={styles.metaLabel}>updated</dt><dd className={styles.metaValue}>{absoluteTime(agent.updated_at)}</dd>
      </dl>

      <div className={styles.section}>
        <h3 className={styles.sectionTitle}>Capabilities</h3>
        {agent.capabilities.length === 0 ? (
          <span className={styles.muted}>None declared.</span>
        ) : (
          <div className={styles.badgeRow}>
            {agent.capabilities.map((c) => (
              <Badge key={c} variant="info" size="sm">{c}</Badge>
            ))}
          </div>
        )}
      </div>

      {agent.admin_state && agent.admin_state !== 'active' && (
        <div className={styles.section}>
          <h3 className={styles.sectionTitle}>Admin metadata</h3>
          <dl className={styles.metaGrid}>
            <dt className={styles.metaLabel}>state</dt>
            <dd className={styles.metaValue}>
              <Badge variant={adminVariant(agent.admin_state)} size="sm">{agent.admin_state}</Badge>
            </dd>
            {agent.admin_reason && (
              <>
                <dt className={styles.metaLabel}>reason</dt>
                <dd className={styles.metaValue}>{agent.admin_reason}</dd>
              </>
            )}
            {agent.admin_set_by && (
              <>
                <dt className={styles.metaLabel}>set by</dt>
                <dd className={styles.metaValue}>{agent.admin_set_by}</dd>
              </>
            )}
            {agent.admin_set_at && (
              <>
                <dt className={styles.metaLabel}>set at</dt>
                <dd className={styles.metaValue}>{absoluteTime(agent.admin_set_at)}</dd>
              </>
            )}
            {agent.admin_expires_at && (
              <>
                <dt className={styles.metaLabel}>auto-reinstate at</dt>
                <dd className={styles.metaValue}>
                  {absoluteTime(agent.admin_expires_at)} ({relativeTime(agent.admin_expires_at)})
                </dd>
              </>
            )}
          </dl>
        </div>
      )}
    </div>
  )
}

export function ActivityPanel({ agent }: { agent: BusAgent }) {
  return (
    <div className={styles.section}>
      <EmptyState
        title="Activity stream coming soon"
        description={`This will surface bus traffic and admin-state changes for ${agent.agent_id}. For now, filter the audit trail by agent_id.`}
      />
      <p className={styles.muted}>
        <Link to={`/audit?agent_id=${encodeURIComponent(agent.agent_id)}`}>Open in Audit Trail →</Link>
      </p>
    </div>
  )
}
