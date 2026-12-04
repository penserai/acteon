import { useIdentity } from '../api/hooks/useIdentity'
import { CursorPagination } from '../components/ui/CursorPagination'
import { useState } from 'react'
import { createDataTableColumnHelper } from '../components/ui/tableFeatures'
import { useEvents, useTransitionEvent } from '../api/hooks/useEvents'
import { PageHeader } from '../components/layout/PageHeader'
import { DataTable } from '../components/ui/DataTable'
import { Badge } from '../components/ui/Badge'
import { Input } from '../components/ui/Input'
import { Drawer } from '../components/ui/Drawer'
import { Button } from '../components/ui/Button'
import { useToast } from '../components/ui/useToast'
import { relativeTime } from '../lib/format'
import type { EventState } from '../types'
import shared from '../styles/shared.module.css'
import styles from './Events.module.css'

const col = createDataTableColumnHelper<EventState>()

export function Events() {
  const { data: identity } = useIdentity()
  return <EventsContent key={JSON.stringify(identity)} />
}

function EventsContent() {
  const [status, setStatus] = useState('')
  const [history, setHistory] = useState<string[]>([])
  const { data, isLoading, isFetching, error, refetch } = useEvents({ status: status || undefined, cursor: history.at(-1) }, history.length)
  const transition = useTransitionEvent()
  const { toast } = useToast()
  const [selected, setSelected] = useState<EventState | null>(null)
  const [targetState, setTargetState] = useState('')

  const handleTransition = () => {
    if (!selected || !targetState) return
    transition.mutate(
      { fingerprint: selected.fingerprint, to: targetState },
      {
        onSuccess: () => { setHistory([]); toast('success', 'State transitioned'); setSelected(null) },
        onError: (e) => toast('error', 'Transition failed', (e as Error).message),
      },
    )
  }

  const columns = [
    col.accessor('fingerprint', {
      header: 'Fingerprint',
      cell: (info) => <span className={styles.fingerprint}>{info.getValue()}</span>,
    }),
    col.accessor('state', { header: 'Current State', cell: (info) => <Badge>{info.getValue()}</Badge> }),
    col.accessor('action_type', { header: 'Action Type', cell: (info) => info.getValue() ?? '-' }),
    col.accessor('updated_at', {
      header: 'Updated',
      cell: (info) => {
        const v = info.getValue()
        return <span className={styles.timestamp}>{v ? relativeTime(v) : '-'}</span>
      },
    }),
  ]

  return (
    <div>
      <PageHeader title="Events" />

      <Input aria-label="Filter by state" placeholder="Filter by state" value={status} onChange={event => { setStatus(event.target.value); setHistory([]) }} />
      <CursorPagination label="Events" history={history} setHistory={setHistory} page={data} error={error} fetching={isFetching} restart={() => { setHistory([]); void refetch() }} />
      {!error && <DataTable
        data={data?.events ?? []}
        columns={columns}
        loading={isLoading}
        onRowClick={setSelected}
        emptyTitle="No events on this page"
        emptyDescription="Events tracked by state machines will appear here."
      />}

      <Drawer open={!!selected} onClose={() => setSelected(null)} title={`Event: ${selected?.fingerprint ?? ''}`}>
        {selected && (
          <div className={styles.drawerContent}>
            <div className={styles.detailsGrid}>
              <div className={styles.detailRow}><span className={shared.detailLabel}>Fingerprint</span><span className={shared.detailValue}>{selected.fingerprint}</span></div>
              <div className={styles.detailRow}><span className={shared.detailLabel}>Current State</span><Badge>{selected.state}</Badge></div>
              <div className={styles.detailRow}><span className={shared.detailLabel}>Action Type</span><span>{selected.action_type ?? '-'}</span></div>
              <div className={styles.detailRow}><span className={shared.detailLabel}>Updated</span><span>{selected.updated_at ?? '-'}</span></div>
            </div>

            <div className={styles.transitionSection}>
              <h3 className={styles.sectionTitle}>Manual Transition</h3>
              <div className={styles.transitionControls}>
                <Input placeholder="Target state (e.g. acknowledged, resolved)" value={targetState} onChange={(e) => setTargetState(e.target.value)} />
                <Button size="sm" onClick={handleTransition} loading={transition.isPending} disabled={!targetState}>
                  Transition
                </Button>
              </div>
            </div>
          </div>
        )}
      </Drawer>
    </div>
  )
}
