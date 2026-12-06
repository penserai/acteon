import { useNavigate } from 'react-router-dom'
import { createDataTableColumnHelper } from '../../components/ui/tableFeatures'
import { DataTable } from '../../components/ui/DataTable'
import { Badge } from '../../components/ui/Badge'
import { relativeTime } from '../../lib/format'
import { useBusConversations, type BusConversation } from '../../api/hooks/useBus'
import styles from '../Bus.module.css'

const convCol = createDataTableColumnHelper<BusConversation>()

export function ConversationsPanel() {
  const navigate = useNavigate()
  const { data, isLoading } = useBusConversations({
  })

  const columns = [
    convCol.accessor('conversation_id', {
      header: 'Conversation',
      cell: (i) => <span className={styles.idCell}>{i.getValue()}</span>,
    }),
    convCol.accessor('state', { header: 'State', cell: (i) => <Badge>{i.getValue()}</Badge> }),
    convCol.accessor('participants', {
      header: 'Participants',
      cell: (i) => {
        const ps = i.getValue() ?? []
        if (ps.length === 0) return <span className={styles.timestampCell}>open</span>
        return ps.slice(0, 3).map((p) => <Badge key={p}>{p}</Badge>)
      },
    }),
    convCol.accessor('events_topic', {
      header: 'Events topic',
      cell: (i) => i.getValue() ? <span className={styles.idCell}>{i.getValue() as string}</span> : <span className={styles.timestampCell}>(default)</span>,
    }),
    convCol.accessor('updated_at', { header: 'Updated', cell: (i) => <span className={styles.timestampCell}>{relativeTime(i.getValue())}</span> }),
  ]

  return (
    <DataTable
      data={data ?? []}
      columns={columns}
      loading={isLoading}
      onRowClick={(row) =>
        navigate(
          `/bus/conversations/${encodeURIComponent(row.conversation_id)}`,
        )
      }
      emptyTitle="No conversations"
      emptyDescription="Conversations are the bus thread primitive. Create one via POST /v1/bus/conversations."
    />
  )
}

