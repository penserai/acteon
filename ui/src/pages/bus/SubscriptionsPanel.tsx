import { useState } from 'react'
import { createDataTableColumnHelper } from '../../components/ui/tableFeatures'
import { Trash2 } from 'lucide-react'
import { DataTable } from '../../components/ui/DataTable'
import { Button } from '../../components/ui/Button'
import { DeleteConfirmModal } from '../../components/ui/DeleteConfirmModal'
import { useToast } from '../../components/ui/useToast'
import {
  useBusSubscriptions,
  useBusSubscriptionLag,
  useDeleteBusSubscription,
  type BusSubscription,
} from '../../api/hooks/useBus'
import styles from '../Bus.module.css'

const subCol = createDataTableColumnHelper<BusSubscription>()

export function SubscriptionsPanel() {
  const { data, isLoading } = useBusSubscriptions({
  })
  const del = useDeleteBusSubscription()
  const { toast } = useToast()
  const [expandedId, setExpandedId] = useState<string | null>(null)
  const [pending, setPending] = useState<BusSubscription | null>(null)

  const columns = [
    subCol.accessor('id', { header: 'ID', cell: (i) => <span className={styles.idCell}>{i.getValue()}</span> }),
    subCol.accessor('topic', { header: 'Topic', cell: (i) => <span className={styles.idCell}>{i.getValue()}</span> }),
    subCol.accessor('starting_offset', { header: 'From' }),
    subCol.accessor('ack_mode', { header: 'Ack mode' }),
    subCol.accessor('dead_letter_topic', {
      header: 'DLQ',
      cell: (i) => (i.getValue() ? <span className={styles.idCell}>{i.getValue() as string}</span> : <span className={styles.timestampCell}>—</span>),
    }),
    subCol.display({
      id: 'actions',
      header: '',
      cell: (i) => (
        <div className={styles.actionButtons}>
          <Button
            variant="secondary"
            size="sm"
            onClick={(e) => {
              e.stopPropagation()
              setExpandedId(expandedId === i.row.original.id ? null : i.row.original.id)
            }}
          >
            {expandedId === i.row.original.id ? 'Hide lag' : 'Show lag'}
          </Button>
          <Button
            variant="danger"
            size="sm"
            onClick={(e) => {
              e.stopPropagation()
              setPending(i.row.original)
            }}
          >
            <Trash2 className="h-4 w-4" />
          </Button>
        </div>
      ),
    }),
  ]

  return (
    <>
      <DataTable
        data={data ?? []}
        columns={columns}
        loading={isLoading}
        emptyTitle="No subscriptions"
        emptyDescription="A subscription is the consumer-group identity for a bus consumer. Create one via POST /v1/bus/subscriptions."
      />
      {expandedId && <SubscriptionLagPanel id={expandedId} />}
      <DeleteConfirmModal
        open={!!pending}
        onClose={() => setPending(null)}
        loading={del.isPending}
        title="Delete subscription"
        name={pending?.id ?? ''}
        warning="The consumer group is removed; in-flight offsets are lost."
        onConfirm={() => {
          if (!pending) return
          del.mutate(pending.id, {
            onSuccess: () => {
              toast('success', 'Subscription deleted')
              setPending(null)
            },
            onError: (err) => toast('error', 'Delete failed', (err as Error).message),
          })
        }}
      />
    </>
  )
}

function SubscriptionLagPanel({ id }: { id: string }) {
  const { data, isLoading } = useBusSubscriptionLag(id)
  if (isLoading) return <div className="mt-4 text-sm text-gray-500">Loading lag…</div>
  if (!data) return null
  return (
    <section className="mt-4 border rounded-lg p-4" style={{ background: 'var(--bg-surface)', borderColor: 'var(--border-default)' }}>
      <h3 className="text-sm font-semibold mb-2">
        {id} — total lag <LagPill lag={data.total_lag} />
      </h3>
      <table className="w-full text-sm">
        <thead>
          <tr className="text-left text-gray-500 text-xs">
            <th className="py-1">Partition</th>
            <th className="py-1">Committed</th>
            <th className="py-1">High water mark</th>
            <th className="py-1">Lag</th>
          </tr>
        </thead>
        <tbody>
          {data.partitions.map((p) => (
            <tr key={p.partition} className="border-t" style={{ borderColor: 'var(--border-default)' }}>
              <td className="py-1">{p.partition}</td>
              <td className="py-1">{p.committed}</td>
              <td className="py-1">{p.high_water_mark}</td>
              <td className="py-1"><LagPill lag={p.lag} /></td>
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  )
}

function LagPill({ lag }: { lag: number }) {
  // Coarse traffic-light. Operators want "is this consumer falling
  // behind?" at a glance — exact thresholds are tunable later.
  const cls = lag === 0 ? styles.lagOk : lag < 1000 ? styles.lagWarn : styles.lagError
  return <span className={`${styles.lagPill} ${cls}`}>{lag.toLocaleString()}</span>
}

