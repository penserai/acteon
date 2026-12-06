import { useState } from 'react'
import { createDataTableColumnHelper } from '../../components/ui/tableFeatures'
import { Trash2 } from 'lucide-react'
import { DataTable } from '../../components/ui/DataTable'
import { Button } from '../../components/ui/Button'
import { DeleteConfirmModal } from '../../components/ui/DeleteConfirmModal'
import { useToast } from '../../components/ui/useToast'
import { relativeTime } from '../../lib/format'
import { useBusTopics, useDeleteBusTopic, type BusTopic } from '../../api/hooks/useBus'
import styles from '../Bus.module.css'

const topicCol = createDataTableColumnHelper<BusTopic>()

export function TopicsPanel() {
  const { data, isLoading } = useBusTopics()
  const del = useDeleteBusTopic()
  const { toast } = useToast()
  const [pending, setPending] = useState<BusTopic | null>(null)

  const columns = [
    topicCol.accessor('kafka_name', { header: 'Kafka topic', cell: (i) => <span className={styles.idCell}>{i.getValue()}</span> }),
    topicCol.accessor('namespace', { header: 'Namespace' }),
    topicCol.accessor('tenant', { header: 'Tenant' }),
    topicCol.accessor('partitions', { header: 'Partitions' }),
    topicCol.accessor('replication_factor', { header: 'Replicas' }),
    topicCol.display({
      id: 'schema',
      header: 'Schema',
      cell: (i) => {
        const t = i.row.original
        return t.schema_subject ? (
          <span className={styles.idCell}>{t.schema_subject} v{t.schema_version}</span>
        ) : (
          <span className={styles.timestampCell}>—</span>
        )
      },
    }),
    topicCol.accessor('created_at', { header: 'Created', cell: (i) => <span className={styles.timestampCell}>{relativeTime(i.getValue())}</span> }),
    topicCol.display({
      id: 'actions',
      header: '',
      cell: (i) => (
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
      ),
    }),
  ]

  return (
    <>
      <DataTable
        data={data ?? []}
        columns={columns}
        loading={isLoading}
        emptyTitle="No bus topics"
        emptyDescription="Create a topic via POST /v1/bus/topics or by deploying an agent that registers an inbox."
      />
      <DeleteConfirmModal
        open={!!pending}
        onClose={() => setPending(null)}
        loading={del.isPending}
        title="Delete bus topic"
        name={pending?.kafka_name ?? ''}
        warning="The backing Kafka topic and all its data are removed too. This cannot be undone."
        onConfirm={() => {
          if (!pending) return
          del.mutate(
            { name: pending.name },
            {
              onSuccess: () => {
                toast('success', 'Topic deleted')
                setPending(null)
              },
              onError: (err) => toast('error', 'Delete failed', (err as Error).message),
            },
          )
        }}
      />
    </>
  )
}

