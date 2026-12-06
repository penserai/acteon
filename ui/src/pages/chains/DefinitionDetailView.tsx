import { useState } from 'react'
import { Pencil, Trash2, ChevronDown } from 'lucide-react'
import { useChainDefinitionDag } from '../../api/hooks/useChains'
import { Button } from '../../components/ui/Button'
import { Tabs } from '../../components/ui/Tabs'
import { ChainDAG } from '../../components/dag/ChainDAG'
import type { ChainDefinition, ChainStepConfig, DagResponse } from '../../types'
import shared from '../../styles/shared.module.css'
import styles from '../ChainDefinitions.module.css'

function stepTypeBadge(step: ChainStepConfig) {
  if (step.sub_chain) return <span className={styles.badgeSubChain}>Sub-Chain</span>
  if (step.parallel) return <span className={styles.badgeParallel}>Parallel</span>
  return <span className={styles.badgeProvider}>Provider</span>
}

// ---- Column definition ----


export function DefinitionDetailView({ name, definition, tab, onTabChange, onEdit, onDelete }: {
  name: string
  definition: ChainDefinition | null
  tab: string
  onTabChange: (t: string) => void
  onEdit: () => void
  onDelete: () => void
}) {
  const { data: dag } = useChainDefinitionDag(name)

  return (
    <div>
      <div className={styles.tabContainer}>
        <Tabs
          tabs={[
            { id: 'overview', label: 'Overview' },
            { id: 'steps', label: 'Steps' },
            { id: 'dag', label: 'DAG' },
          ]}
          active={tab}
          onChange={onTabChange}
          size="sm"
        />
      </div>

      {tab === 'overview' && definition && (
        <div className={styles.detailContent}>
          {([
            ['Name', definition.name],
            ['Failure Policy', definition.on_failure],
            ['Timeout', definition.timeout_seconds ? `${definition.timeout_seconds}s` : '-'],
            ['Steps', String(definition.steps.length)],
            ['Cancel Notification Provider', definition.on_cancel?.provider ?? '-'],
            ['Cancel Notification Action', definition.on_cancel?.action_type ?? '-'],
          ] as [string, string][]).map(([k, v]) => (
            <div key={k} className={shared.detailRow}>
              <span className={shared.detailLabel}>{k}</span>
              <span className={styles.detailValueWrap}>{v}</span>
            </div>
          ))}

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
      )}

      {tab === 'steps' && definition && (
        <div>
          <p className={shared.detailLabel}>{definition.steps.length} step(s)</p>
          <div className={styles.stepList}>
            {definition.steps.map((step) => (
              <ReadOnlyStepCard key={step.name} step={step} />
            ))}
          </div>
        </div>
      )}

      {tab === 'dag' && (
        <div>
          {dag ? (
            <div className={styles.dagContainer}>
              <DagPreview dag={dag} />
            </div>
          ) : (
            <p className={shared.detailLabel}>No DAG data available.</p>
          )}
        </div>
      )}
    </div>
  )
}

// ---- Lazy DAG preview (avoids circular deps by dynamic import) ----


function DagPreview({ dag }: { dag: DagResponse }) {
  // ChainDAG requires a ChainDetailResponse for the fallback path but we pass a dag directly
  const fakeChain = {
    chain_id: '',
    chain_name: dag.chain_name,
    status: dag.status ?? 'completed',
    namespace: '',
    tenant: '',
    current_step: 0,
    total_steps: dag.nodes.length,
    steps: [],
    started_at: '',
    updated_at: '',
    execution_path: [],
  }
  return <ChainDAG chain={fakeChain} dag={dag} />
}

// ---- Read-only step card ----

function ReadOnlyStepCard({ step }: { step: ChainStepConfig }) {
  const [open, setOpen] = useState(false)
  return (
    <div className={styles.stepCard}>
      <button
        type="button"
        className={styles.stepCardHeader}
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
      >
        {stepTypeBadge(step)}
        <span className={styles.stepName}>{step.name}</span>
        <ChevronDown className={`${styles.stepChevron} ${open ? styles.stepChevronOpen : ''}`} aria-hidden />
      </button>
      {open && (
        <div className={styles.stepCardBody}>
          {step.provider && (
            <div className={shared.detailRow}>
              <span className={shared.detailLabel}>Provider</span>
              <span className={shared.detailValue}>{step.provider}</span>
            </div>
          )}
          {step.action_type && (
            <div className={shared.detailRow}>
              <span className={shared.detailLabel}>Action Type</span>
              <span className={shared.detailValue}>{step.action_type}</span>
            </div>
          )}
          {step.sub_chain && (
            <div className={shared.detailRow}>
              <span className={shared.detailLabel}>Sub-Chain</span>
              <span className={shared.detailValue}>{step.sub_chain}</span>
            </div>
          )}
          {step.on_failure && (
            <div className={shared.detailRow}>
              <span className={shared.detailLabel}>On Failure</span>
              <span className={shared.detailValue}>{step.on_failure}</span>
            </div>
          )}
        </div>
      )}
    </div>
  )
}
